#pragma once
// Engine-free rules for the client's guards on engine code paths that crashed (tested in client/test/puppet_rules_test.cpp).

#include <cstddef>
#include <cstdint>

namespace shieldkin::engineguards
{
	// The host's crash at SkyrimVR.exe+02A771C (19338 +0xFBC; docs/re/crash-mq203-guard-crime-dialogue.md "A second one"), decompiled
	// (SkyrimVR.exe 1.4.15): FUN_1402A7690 is a reference's display name. It asks the reference's own name (vfunc 0x190, a re-entry flag
	// at 0x141F88A78), then its base's (+0x40, vfunc 0x190); when both are empty it takes the form at +0x10 of the reference's
	// ExtraLeveledCreature (FUN_140129D90: the extra list at +0x70, type 0x2D) and calls ITS vfunc 0x190 (+0x2A771C). There the form's
	// vtable was garbage (rdx 0x4E84B03C1229A0BF): a freed form. The caller was the AI's random-scene ask (FUN_14067DCC0, the debug line
	// " %s asking for random scene with %s": the asker's name, a run-time Whiterun Guard FF000DC4) on a BSJobs worker. The function already
	// returns null when the extra lookup finds nothing (+0x2A7714 jz), so a form whose vtable is not in the game's image is returned as
	// nothing: that call is never made through a freed object.
	constexpr bool VtableInImage(std::uintptr_t a_vtable, std::uintptr_t a_lo, std::uintptr_t a_hi) { return a_lo != 0 && a_vtable >= a_lo && a_vtable + 0x198 <= a_hi; }

	// Bjorn's first-launch crash at SkyrimVR.exe+1116B82 (`test byte ptr [rbx+0x82], 0x02`, rbx 0; docs/re/crash-rider-path-and-job-graph.md):
	// eleven logs since October, all one of Helgen's arriving riders (Elenwen 000198BC on her Travel 000A9DFE, Tullius on 000AA7D8) on a
	// BSJobs worker, MQ101 37-70. Decompiled (SkyrimVR.exe 1.4.15, SE 88004): FUN_14111DBB0 (MovementPathManagerArbiter, this = rdi,
	// rdx = a BSTSmartPointer to the path it is handed) takes the arbiter's lock (+0x50), then asks FUN_141116B70 whether the path is
	// usable: `mov rcx, [r12]; call +0x1116B70` (+0x111DBEC). FUN_141116B70 reads the path's flags (+0x82, +0xD0) without a null check, and
	// the smart pointer was empty. On "not usable" (al 0) the arbiter already unlocks and returns false (+0x111DD3F): an empty path is
	// one it cannot use, so the guard answers that for it and the call through null is never made.
	constexpr bool PathAskable(const void* a_path) { return a_path != nullptr; }

	// A game's crash at SkyrimVR.exe+02318D3 (`mov dword [rcx+0x15C], 1.0`, rcx 0; docs/re/crash-enable-guard.md): Papyrus
	// ObjectReference.Enable(abFadeIn = true) (native FUN_1409E4100) queues a fade task (vtable 0x141770968, run FUN_1409CB970). When its
	// fade is over it calls FUN_1402318A0, the end of a reference's light fade: the reference's ExtraLight (extra list +0x70, type 0x29,
	// its REFR_LIGHT at +0x10, FUN_14029E9C0) gets wantDimmer (+0x08) -1.0 and its NiLight (+0x00) fade (+0x15C) 1.0, with no check
	// of the NiLight. An actor that put away a lit torch keeps an ExtraLight whose NiLight is null (the biped's torch light removed:
	// FUN_1401D9BF0 sets it with nullptr; only the 3D's unload removes the extra), so Enable(true) on such an actor that is already
	// enabled and loaded wrote through null. The fade's own step (FUN_1402318F0) and the actor's update (+0x5DF5E0) do check it.
	// The finish runs as it is when there is no REFR_LIGHT or it holds a light; otherwise the empty ExtraLight is removed first (the
	// unload's own removal, FUN_14029EDC0 with false), and the finish then finds nothing to fade.
	constexpr bool LightFinishRunsAsIs(const void* a_refrLight, const void* a_niLight) { return a_refrLight == nullptr || a_niLight != nullptr; }

	// Freya's crash at SkyrimVR.exe+115D6EF (r685, docs/re/crash-dragon-movement-diag.md; leg 10, a Blood Dragon's 3D load, twice): when a
	// movement controller's agents and arbiters do not match the configuration it is handed, FUN_14115CB80 builds a diagnostic text it
	// never uses, one `\t<name>\n` line per agent, arbiter and entry, with 12 calls `strcat_s(buf, 0x104, s)` (IAT 0x141580058) into
	// 260-byte stack buffers. A dragon has more names than fit: strcat_s fails (ERANGE), the invalid-parameter path raises a
	// non-continuable exception. No site reads strcat_s's result (objdump: each is followed by a test of the next name or the loop).
	// SafeCat is what those sites call instead (MoveDiagGuard.cpp): it appends what fits, always leaves the buffer terminated, appends
	// nothing from a null source, never fails. It returns how many characters of a_src did not fit (0: all of it did).
	constexpr std::size_t SafeCat(char* a_dst, std::size_t a_size, const char* a_src)
	{
		if (!a_dst || a_size == 0 || !a_src) {
			return 0;  // (nowhere to write, or nothing to append: the buffer is left as it is)
		}
		std::size_t len = 0;
		while (len < a_size && a_dst[len] != '\0') {
			++len;
		}
		if (len == a_size) {  // (no terminator inside the buffer, where strcat_s fails too: ended at its last byte)
			len = a_size - 1;
		}
		std::size_t i = 0;
		while (a_src[i] != '\0' && len + 1 < a_size) {
			a_dst[len++] = a_src[i++];
		}
		a_dst[len] = '\0';
		std::size_t dropped = 0;
		while (a_src[i + dropped] != '\0') {
			++dropped;
		}
		return dropped;
	}

	// (r1142) Three games' crash at SkyrimVR.exe+0C9EBF9 (Bleak Falls Temple, the first 0.35 s after its loading screen; docs/re/crash-room-attach.md).
	// TESObjectCELL::UpdateAnimatedRefsJob (+0x2706F0) runs once per animated reference, on every job thread at once. When a drip emitter's
	// particles start or stop, it moves the emitter's 3D into its room's node, and the engine's test +0x6488A0 decides how: true = put it on
	// the engine's own queue (+0x290120; applied later in the frame by one thread, +0x290340), false = NiNode::AttachChild here and now.
	// The two crash logs of 12-29/30 took the second way on a job thread and read garbage in a new slot of the room's child array. Inferred, not
	// seen: another thread was growing the same array (the engine raises its capacity before it swaps the buffer).
	// Inside that job the answer is always "queue it"; everywhere else the engine's own answer stands.
	constexpr bool QueueRoomMove(bool a_engineQueues, bool a_inAnimatedRefJob) { return a_engineQueues || a_inAnimatedRefJob; }
}
