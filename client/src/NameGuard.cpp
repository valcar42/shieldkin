#include "NameGuard.h"

#include "EngineGuards.h"
#include "Gates.h"

#include <atomic>
#include <cstdint>
#include <cstring>

namespace shieldkin::nameguard
{
	namespace
	{
		// The call in FUN_1402A7690 (a reference's display name) to the ExtraLeveledCreature's form lookup (FUN_140129D90): EngineGuards.h
		constexpr std::uintptr_t kSite = 0x2A770C;
		constexpr std::uintptr_t kLookup = 0x129D90;

		std::uintptr_t             g_lo = 0, g_hi = 0;
		std::atomic<std::uint32_t> g_refused{ 0 };

		// (no C++ objects in a function with __try: MSVC refuses to unwind them) the form's vtable, or 0 when its first word cannot be read
		std::uintptr_t ReadVtable(const void* a_form)
		{
			__try {
				return *reinterpret_cast<const std::uintptr_t*>(a_form);
			} __except (EXCEPTION_EXECUTE_HANDLER) {
				return 0;
			}
		}

		using Lookup_t = void* (*)(void*);
		struct Site
		{
			static void* thunk(void* a_extraList)
			{
				void* form = func(a_extraList);
				if (!form) {
					return nullptr;
				}
				const auto vt = ReadVtable(form);
				if (engineguards::VtableInImage(vt, g_lo, g_hi)) {
					return form;
				}
				if (g_refused.fetch_add(1, std::memory_order_relaxed) < 20) {
					logger::warn("nameguard: a reference's leveled-creature form at {:X} has no vtable in the game (read {:X}): a freed form, not asked its name "
					             "(the host's crash at +0x2A771C; NameBaseGuard)",
						reinterpret_cast<std::uintptr_t>(form), vt);
				}
				return nullptr;
			}
			static inline Lookup_t func = nullptr;
		};
	}

	void Install()
	{
		if (!gates::Get().nameBaseGuard || !REL::Module::IsVR()) {
			return;
		}
		const auto base = REL::Module::get().base();
		const auto* dos = reinterpret_cast<const IMAGE_DOS_HEADER*>(base);
		if (!base || dos->e_magic != IMAGE_DOS_SIGNATURE) {
			logger::warn("nameguard: the game's image header is not readable here: not hooked");
			return;
		}
		const auto* nt = reinterpret_cast<const IMAGE_NT_HEADERS64*>(base + dos->e_lfanew);
		g_lo = base, g_hi = base + nt->OptionalHeader.SizeOfImage;
		const auto  at = REL::Relocation<std::uintptr_t>{ REL::Offset(kSite) }.address();
		const auto  fn = REL::Relocation<std::uintptr_t>{ REL::Offset(kLookup) }.address();
		const auto* code = reinterpret_cast<const std::uint8_t*>(at);
		std::int32_t rel = 0;
		std::memcpy(&rel, code + 1, sizeof(rel));
		if (code[0] != 0xE8 || at + 5 + static_cast<std::intptr_t>(rel) != fn) {
			logger::warn("nameguard: +0x{:X} is not the call to the leveled-creature lookup here (another plugin's hook, another build?): left alone", kSite);
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-nameguard" };
		tramp.create(64);
		Site::func = reinterpret_cast<Lookup_t>(tramp.write_call<5>(at, &Site::thunk));
		logger::info("nameguard: the display name's leveled-creature fall-back checks its form's vtable (image {:X}-{:X}) (NameBaseGuard)", g_lo, g_hi);
	}
}
