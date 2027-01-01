#include "RoomAttachGuard.h"

#include "EngineGuards.h"
#include "Gates.h"

#include <array>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstring>

namespace shieldkin::roomattachguard
{
	namespace
	{
		// SkyrimVR.exe 1.4.15, read from the image (docs/re/crash-room-attach.md)
		constexpr std::uintptr_t kJobSite = 0x270753;    // in TESObjectCELL::UpdateAnimatedRefsJob (+0x2706F0): the call that updates one reference
		constexpr std::uintptr_t kUpdateOne = 0x272690;  // (cell, time in xmm1, the reference's pointer)
		constexpr std::uintptr_t kQueues = 0x6488A0;     // "queue this change?": true when another thread is inside the engine's guarded work
		// every call to kQueues in +0x2806E0 (a reference's 3D into its room) and in its helper +0x2800A0
		constexpr std::array<std::uintptr_t, 12> kAskSites{ 0x280EB3, 0x280F3C, 0x280F94, 0x280FB8,
			0x28023F, 0x28025E, 0x280331, 0x280353, 0x28049C, 0x2804CC, 0x28054A, 0x2805AA };

		// what the engine's test reads, for the log only
		constexpr std::uintptr_t kJobLists = 0x2FEB130;   // the job list manager; its mode at +0x74 (1: a frame's lists run, 2: loading)
		constexpr std::uintptr_t kInside = 0x2FFF0E0;     // the mask of threads inside guarded work, one bit each (32 bits)
		constexpr std::uintptr_t kThreadsSeen = 0x1EAD598;  // how many threads were ever given a bit (past 32 they share)

		thread_local int t_inJob = 0;  // this thread is inside the animated-refs job's update of a reference

		std::atomic<std::uint32_t> g_turned{ 0 };  // room moves the engine would have made on a job thread, queued instead

		void Note()
		{
			const auto n = g_turned.fetch_add(1, std::memory_order_relaxed) + 1;
			if (!REL::Module::IsVR() || (n > 40 && n % 1000 != 0)) {
				return;
			}
			static REL::Relocation<std::byte**>    lists{ REL::Offset(kJobLists) };
			static REL::Relocation<std::uint32_t*> inside{ REL::Offset(kInside) };
			static REL::Relocation<std::uint32_t*> seen{ REL::Offset(kThreadsSeen) };
			const auto* const manager = *lists.get();
			const int         mode = manager ? *reinterpret_cast<const int*>(manager + 0x74) : -1;
			logger::info("roomattach: a reference's move to its room queued, not made on job thread {} ({} so far; list mode {}, threads inside {:08X}, threads seen {}) (the +0x0C9EBF9 crash; RoomAttachQueued)",
				GetCurrentThreadId(), n, mode, *inside.get(), *seen.get());
		}

		using UpdateOne_t = std::uint64_t (*)(void*, float, void*);
		struct JobSite
		{
			static std::uint64_t thunk(void* a_cell, float a_time, void* a_ref)
			{
				++t_inJob;
				const auto r = func(a_cell, a_time, a_ref);
				--t_inJob;
				return r;
			}
			static inline UpdateOne_t func = nullptr;
		};

		using Queues_t = bool (*)();
		struct AskSite
		{
			static bool thunk()
			{
				const bool engine = func();
				const bool queue = engineguards::QueueRoomMove(engine, t_inJob > 0);
				if (queue && !engine) {
					Note();
				}
				return queue;
			}
			static inline Queues_t func = nullptr;
		};

		// the 5-byte E8 call at a_at goes to a_fn (the site is this build's, not another plugin's hook)
		bool IsCallTo(std::uintptr_t a_at, std::uintptr_t a_fn)
		{
			const auto*  code = reinterpret_cast<const std::uint8_t*>(a_at);
			std::int32_t rel = 0;
			std::memcpy(&rel, code + 1, sizeof(rel));
			return code[0] == 0xE8 && a_at + 5 + static_cast<std::intptr_t>(rel) == a_fn;
		}
	}

	void Install()
	{
		if (!gates::Get().roomAttachQueued || !REL::Module::IsVR()) {
			return;  // (the offsets are VR 1.4.15's; Special Edition needs its own before it is covered)
		}
		const auto At = [](std::uintptr_t a_offset) { return REL::Relocation<std::uintptr_t>{ REL::Offset(a_offset) }.address(); };
		if (!IsCallTo(At(kJobSite), At(kUpdateOne))) {
			logger::warn("roomattach: +0x{:X} is not the animated-refs job's call here (another build, another plugin's hook?): all left alone (RoomAttachQueued)", kJobSite);
			return;
		}
		for (const auto site : kAskSites) {
			if (!IsCallTo(At(site), At(kQueues))) {
				logger::warn("roomattach: +0x{:X} is not the call to the engine's queue test here (another build, another plugin's hook?): all left alone (RoomAttachQueued)", site);
				return;
			}
		}
		// set before any site is written: a job thread may take a new call at once
		JobSite::func = reinterpret_cast<UpdateOne_t>(At(kUpdateOne));
		AskSite::func = reinterpret_cast<Queues_t>(At(kQueues));
		static SKSE::Trampoline tramp{ "shieldkin-roomattach" };
		tramp.create(64);  // (two 14-byte stubs: the calls to one function share one)
		for (const auto site : kAskSites) {
			(void)tramp.write_call<5>(At(site), &AskSite::thunk);
		}
		(void)tramp.write_call<5>(At(kJobSite), &JobSite::thunk);
		logger::info("roomattach: the animated-refs job queues its room moves ({} sites; the +0x0C9EBF9 crash; RoomAttachQueued)", kAskSites.size() + 1);
	}
}
