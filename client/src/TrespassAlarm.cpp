#include "TrespassAlarm.h"

#include "Gates.h"
#include "Net.h"

#include <atomic>
#include <cstring>

namespace shieldkin::trespassalarm
{
	namespace
	{
		bool             g_installed = false;
		std::uintptr_t   g_stub = 0;  // the entry's first 8 bytes, then a jump back
		std::atomic<int> g_refused{ 0 };

		// Actor::TrespassAlarm(trespasser, the warner or the unlocked reference, owner, crime id or -1) (CRIME.md 3b)
		using AlarmFn = void (*)(RE::Actor*, RE::TESObjectREFR*, RE::TESForm*, std::int32_t);

		void Thunk(RE::Actor* a_who, RE::TESObjectREFR* a_ref, RE::TESForm* a_owner, std::int32_t a_crime)
		{
			if (net::MyId() != 0 && gates::Get().blockTrespassAlarm) {
				if (g_refused.fetch_add(1, std::memory_order_relaxed) < 200) {
					logger::info("trespass: this engine's TrespassAlarm (trespasser {:08X}, by {:08X}, owner {:08X}, crime {}) not run: the server judges trespass (BlockTrespassAlarm)",
						a_who ? a_who->GetFormID() : 0u, a_ref ? a_ref->GetFormID() : 0u, a_owner ? a_owner->GetFormID() : 0u, a_crime);
				}
				return;
			}
			reinterpret_cast<AlarmFn>(g_stub)(a_who, a_ref, a_owner, a_crime);
		}
	}

	void Install()
	{
		if (g_installed || !gates::Get().blockTrespassAlarm || !REL::Module::IsVR()) {
			return;
		}
		// the entry (Ghidra over 1.4.15, out/reports/r897/tr_entry.txt): mov [rsp+0x10],rdx; push rbp; push rsi; push rdi
		// (48 89 54 24 10 55 56 57): eight bytes of whole instructions with no RIP-relative operand, so they run as they are from the stub
		REL::Relocation<std::uintptr_t> entry{ REL::Offset(0x5E7C80) };
		static constexpr std::uint8_t   kEntry[8]{ 0x48, 0x89, 0x54, 0x24, 0x10, 0x55, 0x56, 0x57 };
		if (std::memcmp(reinterpret_cast<const void*>(entry.address()), kEntry, sizeof kEntry) != 0) {
			logger::warn("trespass: BlockTrespassAlarm NOT installed: +0x5E7C80 is not TrespassAlarm's entry (mov [rsp+0x10],rdx; push rbp/rsi/rdi): another plugin's hook?");
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-trespass-alarm" };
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
		logger::info("trespass: BlockTrespassAlarm installed: TrespassAlarm's entry hooked (in a session the server judges trespass)");
	}
}
