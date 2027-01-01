#include "PathGuard.h"

#include "EngineGuards.h"
#include "Gates.h"

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstring>

namespace shieldkin::pathguard
{
	namespace
	{
		// The call in FUN_14111DBB0 (MovementPathManagerArbiter, SE 88004) to the path's "usable" test FUN_141116B70: EngineGuards.h
		constexpr std::uintptr_t kSite = 0x111DBEC;
		constexpr std::uintptr_t kUsable = 0x1116B70;

		std::atomic<std::uint32_t> g_refused{ 0 };

		using Usable_t = bool (*)(void*);
		struct Site
		{
			static bool thunk(void* a_path)
			{
				if (engineguards::PathAskable(a_path)) {
					return func(a_path);
				}
				if (g_refused.fetch_add(1, std::memory_order_relaxed) < 20) {
					logger::warn("pathguard: the movement arbiter was handed an empty path: not usable, not read (the rider crash at +0x1116B82; RiderPathGuard)");
				}
				return false;
			}
			static inline Usable_t func = nullptr;
		};

		// (r556/r567) Freya's +0x071878F crash (mq-run leg 10, batch-1210-1759): FUN_140718750 walks a movement agent's list (list+0x00
		// the slots, list+0x10 a 32-bit count; `cmp [rcx+0x10], ebx`) and calls each non-null slot's vfunc 1. One slot pointed at an
		// object whose vtable word was 0 (a dead entry left in the list), so `call [rax+8]` read address 8. The walk already skips a null
		// slot, so a dead slot is set to null first: it is skipped, nothing else changes. Only the call from FUN_140714800 (+0x714895,
		// under that function's lock at this+0x70) is hooked; the other caller (FUN_140716610) is left alone. It hides one symptom of an
		// engine race, it does not fix the race (out/reports/r556/notes.md). Signature from the 1.4.15 image: (rcx list, edx id, r8 other)
		// -> al.
		constexpr std::uintptr_t kListSite = 0x714895;
		constexpr std::uintptr_t kListWalk = 0x718750;

		std::atomic<std::uint32_t> g_deadSlots{ 0 };

		using Walk_t = bool (*)(void*, std::uint32_t, void*);
		struct ListSite
		{
			static bool thunk(void* a_list, std::uint32_t a_id, void* a_other)
			{
				auto* const slots = a_list ? *static_cast<void***>(a_list) : nullptr;
				const auto  count = a_list ? *reinterpret_cast<const std::uint32_t*>(static_cast<std::byte*>(a_list) + 0x10) : 0u;
				for (std::uint32_t i = 0; slots && i < count; ++i) {
					if (slots[i] && *static_cast<const std::uintptr_t*>(slots[i]) == 0) {
						if (g_deadSlots.fetch_add(1, std::memory_order_relaxed) < 20) {
							logger::warn("pathguard: a movement agent's list slot {} of {} holds a dead entry (vtable 0): skipped (the +0x071878F crash; RiderPathGuard)", i, count);
						}
						slots[i] = nullptr;
					}
				}
				return func(a_list, a_id, a_other);
			}
			static inline Walk_t func = nullptr;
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
		if (!gates::Get().riderPathGuard || !REL::Module::IsVR()) {
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-pathguard" };
		tramp.create(64);
		const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(kSite) }.address();
		const auto fn = REL::Relocation<std::uintptr_t>{ REL::Offset(kUsable) }.address();
		if (!IsCallTo(at, fn)) {
			logger::warn("pathguard: +0x{:X} is not the call to the path's usable test here (another plugin's hook, another build?): left alone", kSite);
		} else {
			Site::func = reinterpret_cast<Usable_t>(tramp.write_call<5>(at, &Site::thunk));
			logger::info("pathguard: the movement arbiter's path test refuses an empty path (RiderPathGuard)");
		}
		const auto lat = REL::Relocation<std::uintptr_t>{ REL::Offset(kListSite) }.address();
		const auto lfn = REL::Relocation<std::uintptr_t>{ REL::Offset(kListWalk) }.address();
		if (!IsCallTo(lat, lfn)) {
			logger::warn("pathguard: +0x{:X} is not the call to the movement agent list's walk here (another plugin's hook, another build?): left alone", kListSite);
			return;
		}
		ListSite::func = reinterpret_cast<Walk_t>(tramp.write_call<5>(lat, &ListSite::thunk));
		logger::info("pathguard: a movement agent's list walk skips dead entries (vtable 0) (RiderPathGuard)");
	}
}
