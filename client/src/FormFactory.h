#pragma once
// The engine's form factories without address-library id 514349 (r910).
//
// CommonLib's RE::IFormFactory::GetFormFactoryByType reads the "factories are initialised" byte through id 514349. The stock
// "VR Address Library for SKSEVR" (checked: 0.322.0 of 21 Dec 2026) gives 0x1EC3CB3 for that id, which is the Special Edition
// address left unconverted: an unrelated zero byte in SkyrimVR.exe. With a stock library the lookup therefore returns nullptr
// and every console-command script this plugin makes fails without a crash (docs/re/514349-formfactories-initialized.md).
// Our own game PC never showed it, because its library carries tools/re/addrlib-overrides.csv.
//
// Skyrim VR has one executable, 1.4.15. In it the table of 0x8A factories is at 0x1F88B40 (id 514355, which the stock library
// has right) and the byte is 0x2D below it at 0x1F88B13 (FUN_1401a19c0 tests it before walking the table). On that executable
// both are read at their fixed offsets and the library is not asked; anywhere else CommonLib's own lookup stands.
namespace shieldkin
{
	inline constexpr std::uintptr_t kVrFormFactories = 0x1F88B40;
	inline constexpr std::uintptr_t kVrFormFactoriesInitialized = 0x1F88B13;

	// Whether the fixed offsets above apply: Skyrim VR 1.4.15 and nothing else.
	[[nodiscard]] inline bool FixedFormFactories()
	{
		return REL::Module::IsVR() && REL::Module::get().version() == REL::Version{ 1, 4, 15, 0 };
	}

	// { the table, whether the engine has filled it }.
	[[nodiscard]] inline std::pair<RE::IFormFactory**, bool> FormFactories()
	{
		if (REL::Module::IsVR() && FixedFormFactories()) {
			static const REL::Relocation<RE::IFormFactory**> table{ REL::Offset(kVrFormFactories) };
			static const REL::Relocation<bool*>              ready{ REL::Offset(kVrFormFactoriesInitialized) };
			return { table.get(), *ready.get() };
		}
		return RE::IFormFactory::GetFormFactories();
	}

	[[nodiscard]] inline RE::IFormFactory* FormFactoryByType(RE::FormType a_type)
	{
		if (a_type >= RE::FormType::Max) {
			return nullptr;
		}
		const auto [table, ready] = FormFactories();
		return ready && table ? table[std::to_underlying(a_type)] : nullptr;
	}
}
