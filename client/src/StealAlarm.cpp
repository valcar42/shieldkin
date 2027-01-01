#include "StealAlarm.h"

#include "Gates.h"
#include "Net.h"

#include <atomic>
#include <cstring>

namespace shieldkin::stealalarm
{
	namespace
	{
		bool              g_installed = false;
		std::uintptr_t    g_stub = 0;  // the entry's first 7 bytes, then a jump back
		std::atomic<int>  g_refused{ 0 };

		// Actor::StealAlarm(thief, stolen-from reference, item, count, total value, owner, allow warning)
		using StealFn = void (*)(RE::Actor*, RE::TESObjectREFR*, RE::TESForm*, std::int32_t, std::int32_t, RE::TESForm*, bool);

		void Thunk(RE::Actor* a_thief, RE::TESObjectREFR* a_ref, RE::TESForm* a_item, std::int32_t a_count, std::int32_t a_total, RE::TESForm* a_owner, bool a_warn)
		{
			if (net::MyId() != 0 && gates::Get().blockStealAlarm) {
				if (g_refused.fetch_add(1, std::memory_order_relaxed) < 200) {
					logger::info("theft: this engine's StealAlarm (thief {:08X}, from {:08X}, item {:08X} x{}, owner {:08X}) not run: the server judges the theft (BlockStealAlarm)",
						a_thief ? a_thief->GetFormID() : 0u, a_ref ? a_ref->GetFormID() : 0u, a_item ? a_item->GetFormID() : 0u, a_count, a_owner ? a_owner->GetFormID() : 0u);
				}
				return;
			}
			reinterpret_cast<StealFn>(g_stub)(a_thief, a_ref, a_item, a_count, a_total, a_owner, a_warn);
		}
	}

	void Install()
	{
		if (g_installed || !gates::Get().blockStealAlarm || !REL::Module::IsVR()) {
			return;
		}
		// the entry (Ghidra over 1.4.15, out/reports/r890/steal_entry.txt): mov rax,rsp; mov [rax+0x20],r9d (48 8B C4 44 89 48 20): seven bytes
		// of whole instructions with no RIP-relative operand, so they run as they are from the stub
		REL::Relocation<std::uintptr_t> entry{ REL::Offset(0x5E5DC0) };
		static constexpr std::uint8_t   kEntry[7]{ 0x48, 0x8B, 0xC4, 0x44, 0x89, 0x48, 0x20 };
		if (std::memcmp(reinterpret_cast<const void*>(entry.address()), kEntry, sizeof kEntry) != 0) {
			logger::warn("theft: BlockStealAlarm NOT installed: +0x5E5DC0 is not StealAlarm's entry (mov rax,rsp; mov [rax+0x20],r9d): another plugin's hook?");
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-steal-alarm" };
		tramp.create(64);
		auto* stub = static_cast<std::uint8_t*>(tramp.allocate(sizeof kEntry + 14));
		std::memcpy(stub, kEntry, sizeof kEntry);
		const std::uint8_t jmp[6]{ 0xFF, 0x25, 0x00, 0x00, 0x00, 0x00 };  // jmp [rip+0] -> the address after it
		std::memcpy(stub + sizeof kEntry, jmp, sizeof jmp);
		const std::uintptr_t back = entry.address() + sizeof kEntry;
		std::memcpy(stub + sizeof kEntry + sizeof jmp, &back, sizeof back);
		g_stub = reinterpret_cast<std::uintptr_t>(stub);
		tramp.write_branch<5>(entry.address(), reinterpret_cast<std::uintptr_t>(&Thunk));
		g_installed = true;
		logger::info("theft: BlockStealAlarm installed: StealAlarm's entry hooked (in a session the server judges every theft)");
	}
}
