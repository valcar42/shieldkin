#include "LightGuard.h"

#include "EngineGuards.h"
#include "Gates.h"

#include <atomic>
#include <cstdint>
#include <cstring>

namespace shieldkin::lightguard
{
	namespace
	{
		// The call in FUN_1409CB970 (the fade task of Papyrus ObjectReference.Enable(abFadeIn = true)) to the end of the reference's light
		// fade, FUN_1402318A0: EngineGuards.h LightFinishRunsAsIs, docs/re/crash-enable-guard.md
		constexpr std::uintptr_t kSite = 0x9CBABA;
		constexpr std::uintptr_t kFinish = 0x2318A0;
		constexpr std::uintptr_t kRefrLight = 0x29E9C0;   // TESObjectREFR -> its ExtraLight's REFR_LIGHT (null: none)
		constexpr std::uintptr_t kRemoveLight = 0x29EDC0; // TESObjectREFR, false: releases its NiLight (if any) and removes the ExtraLight

		std::atomic<std::uint32_t> g_cleared{ 0 };

		using Finish_t = void (*)(RE::TESObjectREFR*);
		using RefrLight_t = void* (*)(RE::TESObjectREFR*);
		using RemoveLight_t = void (*)(RE::TESObjectREFR*, bool);

		struct Site
		{
			static void thunk(RE::TESObjectREFR* a_ref)
			{
				// (the two engine calls are resolved in Install, behind its IsVR() check: these are SkyrimVR 1.4.15 offsets)
				if (a_ref && refrLight && removeLight) {
					auto* rl = static_cast<void**>(refrLight(a_ref));
					if (!engineguards::LightFinishRunsAsIs(rl, rl ? *rl : nullptr)) {
						removeLight(a_ref, false);
						if (g_cleared.fetch_add(1, std::memory_order_relaxed) < 20) {
							logger::warn("lightguard: {:08X} '{}' ends a script Enable's fade-in holding an ExtraLight with no light (a torch put away): "
							             "the empty ExtraLight removed, not written through (the crash at +0x2318D3; EnableFadeLightGuard)",
								a_ref->GetFormID(), a_ref->GetName());
						}
					}
				}
				func(a_ref);
			}
			static inline Finish_t func = nullptr;
			static inline RefrLight_t refrLight = nullptr;
			static inline RemoveLight_t removeLight = nullptr;
		};
	}

	void Install()
	{
		if (!gates::Get().enableFadeLightGuard || !REL::Module::IsVR()) {
			return;
		}
		const auto  at = REL::Relocation<std::uintptr_t>{ REL::Offset(kSite) }.address();
		const auto  fn = REL::Relocation<std::uintptr_t>{ REL::Offset(kFinish) }.address();
		const auto* code = reinterpret_cast<const std::uint8_t*>(at);
		std::int32_t rel = 0;
		std::memcpy(&rel, code + 1, sizeof(rel));
		if (code[0] != 0xE8 || at + 5 + static_cast<std::intptr_t>(rel) != fn) {
			logger::warn("lightguard: +0x{:X} is not the call to the light fade's end here (another plugin's hook, another build?): left alone", kSite);
			return;
		}
		Site::refrLight = reinterpret_cast<RefrLight_t>(REL::Relocation<std::uintptr_t>{ REL::Offset(kRefrLight) }.address());
		Site::removeLight = reinterpret_cast<RemoveLight_t>(REL::Relocation<std::uintptr_t>{ REL::Offset(kRemoveLight) }.address());
		static SKSE::Trampoline tramp{ "shieldkin-lightguard" };
		tramp.create(64);
		Site::func = reinterpret_cast<Finish_t>(tramp.write_call<5>(at, &Site::thunk));
		logger::info("lightguard: a script Enable's fade-in end skips an ExtraLight with no light (EnableFadeLightGuard)");
	}
}
