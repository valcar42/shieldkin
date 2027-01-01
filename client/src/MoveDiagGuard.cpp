#include "MoveDiagGuard.h"

#include "EngineGuards.h"
#include "Gates.h"

#include <array>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <string>

namespace shieldkin::movediagguard
{
	namespace
	{
		// FUN_14115CB80 (SkyrimVR.exe 1.4.15, the movement controller's reconfiguration; docs/re/crash-dragon-movement-diag.md): its 12
		// `call [rip+disp]` (FF 15) sites through the IAT slot of api-ms-win-crt-string-l1-1-0!strcat_s, each `strcat_s(buf, 0x104, s)`,
		// none reading the result (read from the image: out/reports/r686/pe_check.py, strcat_sites.dis.txt in the main checkout).
		constexpr std::uintptr_t kFnLo = 0x115CB80;
		constexpr std::uintptr_t kFnHi = 0x115D92D;
		constexpr std::uintptr_t kStrcatSlot = 0x1580058;
		constexpr std::array<std::uintptr_t, 12> kSites{ 0x115D633, 0x115D669, 0x115D682, 0x115D6B3, 0x115D6E9, 0x115D702,
			0x115D734, 0x115D761, 0x115D77A, 0x115D7B3, 0x115D7EA, 0x115D803 };
		static_assert(kSites.front() >= kFnLo && kSites.back() + 6 <= kFnHi);

		std::atomic<std::uint32_t> g_cuts{ 0 };    // calls that cut a text
		std::atomic<std::uint32_t> g_logged{ 0 };  // lines logged (at most 20)

		// strcat_s's place at those sites: the x64 ABI's (rcx dst, rdx size, r8 src) -> eax errno_t, always 0 (nothing reads it)
		int SafeCatSite(char* a_dst, std::size_t a_size, const char* a_src)
		{
			// a buffer with room before this call: its first cut (the later appends to the full buffer are counted, not logged)
			const bool room = a_dst && a_size > 0 && ::strnlen(a_dst, a_size) + 1 < a_size;
			const auto dropped = engineguards::SafeCat(a_dst, a_size, a_src);
			if (dropped) {
				const auto n = g_cuts.fetch_add(1, std::memory_order_relaxed) + 1;
				if (room && g_logged.fetch_add(1, std::memory_order_relaxed) < 20) {
					std::string name;  // (the name that did not fit, printable characters only: the engine's lines are `\t<name>\n`)
					for (std::size_t k = 0; a_src && a_src[k] != '\0' && k < 64; ++k) {
						if (const auto c = static_cast<unsigned char>(a_src[k]); c >= 0x20 && c < 0x7F) {
							name += static_cast<char>(c);
						}
					}
					logger::warn("movediag: a movement controller's configuration did not match; the engine's diagnostic text was cut ({} characters dropped from '{}', {} cuts so far; the dragon crash at +0x115D6EF absorbed; MoveDiagGuard)",
						dropped, name, n);
				}
			}
			return 0;
		}

		// the 6-byte `FF 15 disp32` call at a_at goes through the slot at a_slot (this build's site, not another plugin's hook)
		bool IsSlotCall(std::uintptr_t a_at, std::uintptr_t a_slot)
		{
			const auto*  code = reinterpret_cast<const std::uint8_t*>(a_at);
			std::int32_t rel = 0;
			std::memcpy(&rel, code + 2, sizeof(rel));
			return code[0] == 0xFF && code[1] == 0x15 && a_at + 6 + static_cast<std::intptr_t>(rel) == a_slot;
		}
	}

	void Install()
	{
		if (!gates::Get().moveDiagGuard || !REL::Module::IsVR()) {
			return;
		}
		const auto slot = REL::Relocation<std::uintptr_t>{ REL::Offset(kStrcatSlot) }.address();
		std::array<std::uintptr_t, kSites.size()> at{};
		for (std::size_t i = 0; i < kSites.size(); ++i) {
			at[i] = REL::Relocation<std::uintptr_t>{ REL::Offset(kSites[i]) }.address();
			if (!IsSlotCall(at[i], slot)) {
				// all or none: one site that is not the strcat_s call means another build or another plugin's patch here
				logger::warn("movediag: +0x{:X} is not FUN_14115CB80's strcat_s call here (another build, another plugin's hook?): all 12 left alone (MoveDiagGuard)", kSites[i]);
				return;
			}
		}
		static SKSE::Trampoline tramp{ "shieldkin-movediag" };
		tramp.create(64);  // (one 8-byte address slot, shared by the 12 calls to the same function)
		for (const auto a : at) {
			(void)tramp.write_call<6>(a, &SafeCatSite);
		}
		logger::info("movediag: FUN_14115CB80's 12 strcat_s calls cut its diagnostic text to its buffers instead of failing (MoveDiagGuard)");
	}
}
