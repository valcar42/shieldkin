#pragma once

// (r994, 12-24) Packing an object for a Papyrus call as the type the function declares (ScriptArgRules.h says why and which).
// Main thread, inside the call: nothing is kept.

#include "ScriptArgRules.h"

#include <optional>
#include <string>

namespace shieldkin::script
{
	// The VM's id of `a_wanted` when `a_form` is one (its own script type or a parent of it); else the form's own. Only ever a cast
	// upwards: a name that is not a parent (an alias, a script of a mod, a typo) leaves the form as it was packed before.
	inline RE::VMTypeID TypeFor(const RE::TESForm* a_form, const std::string& a_wanted)
	{
		const auto own = static_cast<RE::VMTypeID>(a_form->GetFormType());
		auto*      vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
		if (!vm || a_wanted.empty()) {
			return own;
		}
		RE::VMTypeID            id = own;
		const RE::BSFixedString name(a_wanted.c_str());
		if (!vm->GetTypeIDForScriptObject(name, id) || id == own) {
			return own;
		}
		RE::BSTSmartPointer<RE::BSScript::ObjectTypeInfo> mine, want;
		if (!vm->GetScriptObjectType(own, mine) || !vm->GetScriptObjectType(id, want) || !mine || !want) {
			return own;
		}
		for (const RE::BSScript::ObjectTypeInfo* t = mine.get(); t; t = t->GetParent()) {
			if (t == want.get()) {
				return id;
			}
		}
		return own;
	}

	// `a_typed` false: the form's own type, as before r994.
	inline void PackForm(RE::BSScript::Variable& a_dst, RE::FormID a_id, const std::string& a_wanted, bool a_typed)
	{
		if (auto* f = RE::TESForm::LookupByID(a_id)) {
			RE::BSScript::PackHandle(&a_dst, f, a_typed ? TypeFor(f, a_wanted) : static_cast<RE::VMTypeID>(f->GetFormType()));
		} else {
			a_dst.SetNone();
		}
	}

	inline int HeldBy(RE::TESObjectREFR* a_who, const RE::TESBoundObject* a_obj)
	{
		int n = 0;
		for (const auto& [o, c] : a_who->GetInventoryCounts([a_obj](RE::TESBoundObject& a_o) { return &a_o == a_obj; })) {
			n += c;
		}
		return n;
	}

	// The item as one thing a pack can hold and count. A leveled list and a form list are not: the script's AddItem draws from them.
	inline RE::TESBoundObject* Countable(RE::FormID a_id)
	{
		auto* o = RE::TESForm::LookupByID<RE::TESBoundObject>(a_id);
		return o && !o->Is(RE::FormType::LeveledItem) ? o : nullptr;
	}

	struct Added
	{
		int before{}, after{};
	};

	// The engine's own add on our player, at once (the call PlayerAddDirect makes, proven in the games: qitem-count-dup). It says nothing
	// on the screen; the callers have their own line. nullopt: not a thing it can add (Countable).
	inline std::optional<Added> AddNow(RE::FormID a_id, int a_n)
	{
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* obj = Countable(a_id);
		if (!player || !obj || a_n <= 0) {
			return std::nullopt;
		}
		Added out;
		out.before = HeldBy(player, obj);
		player->AddObjectToContainer(obj, nullptr, a_n, nullptr);
		out.after = HeldBy(player, obj);
		return out;
	}
}
