#include "SafeMove.h"

#include "Gates.h"
#include "MoveRules.h"

#include <chrono>
#include <mutex>

namespace shieldkin::safemove
{
	namespace
	{
		std::mutex       g_lock;  // (a leaf: nothing is called while it is held)
		moverules::Book  g_book;

		double Now()
		{
			return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
		}
	}

	bool Ready(RE::TESObjectREFR* a_ref, bool a_place, const char* a_who)
	{
		if (!a_ref) {
			return false;
		}
		const bool gate = gates::Get().safeActorMove;
		if (!gate) {
			return true;
		}
		const auto*       actor = a_ref->As<RE::Actor>();
		auto*             ui = RE::UI::GetSingleton();
		moverules::Facts  f;
		f.actor = actor != nullptr;
		f.created = a_ref->GetFormID() >= 0xFF000000;
		f.initialised = a_ref->IsInitialized();
		f.race = actor && actor->GetRace() != nullptr;
		f.deleted = a_ref->IsDeleted();
		f.place = a_place;
		f.loading = ui && ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME);
		const auto what = moverules::Judge(gate, f);

		moverules::Book::Said said;
		{
			std::scoped_lock l(g_lock);
			said = g_book.Ask(a_ref->GetFormID(), what, Now());
		}
		if (said.held) {
			const auto* cell = a_ref->GetParentCell();
			logger::warn("move: {:08X} not moved by {}: {} (flags {:08X}, race {}, cell {:08X} state {}): held, asked again (SafeActorMove)", a_ref->GetFormID(), a_who,
				moverules::Why(what), a_ref->GetFormFlags(), f.race ? "set" : "null", cell ? cell->GetFormID() : 0u, cell ? static_cast<int>(cell->cellState.get()) : -1);
		} else if (said.moved) {
			logger::info("move: {:08X} may be moved now ({}), held {:.2f} s, {} asks (SafeActorMove)", a_ref->GetFormID(), a_who, said.after, said.asks);
		}
		return what == moverules::Verdict::kMove;
	}

	bool To(RE::TESObjectREFR* a_ref, RE::TESObjectREFR* a_target, const char* a_who)
	{
		if (!a_target || !Ready(a_ref, a_target->GetParentCell() != nullptr, a_who)) {
			return false;
		}
		a_ref->MoveTo(a_target);
		return true;
	}

	bool Into(RE::Actor* a_actor, RE::TESObjectCELL* a_cell, RE::TESWorldSpace* a_world, const RE::NiPoint3& a_at, const char* a_who)
	{
		if (!Ready(a_actor, a_cell != nullptr, a_who)) {
			return false;
		}
		// (TESObjectREFR::MoveTo_Impl: private in CommonLib, called by its id as CommonLib's MoveTo does)
		using move_t = void(RE::TESObjectREFR*, const RE::ObjectRefHandle&, RE::TESObjectCELL*, RE::TESWorldSpace*, const RE::NiPoint3&, const RE::NiPoint3&);
		static const REL::Relocation<move_t> moveTo{ RELOCATION_ID(56227, 56626) };
		moveTo(a_actor, a_actor->CreateRefHandle(), a_cell, a_world, a_at, a_actor->data.angle);
		return true;
	}
}
