#pragma once

// (r994, 12-24) Which script type an object must be packed as when we call a Papyrus function (engine-free: client/test/script_args_test.cpp).
//
// The VM compares an argument's type with the parameter's exactly: it does not accept a child type. A compiled script never notices, for
// the compiler puts a `cast` before each such argument. Our calls packed every form as its own native type (a garnet as MiscObject, the
// player as Actor), so a call whose parameter is the parent type (AddItem(Form), ForceRefTo(ObjectReference), VisualEffect.Stop(
// ObjectReference)) was refused with "Type mismatch for argument 1." AFTER the dispatch had said yes, and nothing ran. Calls whose
// parameter is the form's own type (AddPerk(Perk), TeachWord(WordOfPower), MoveTo a plain reference) always worked.

#include <string>
#include <string_view>

namespace shieldkin::script
{
	inline std::string Lower(std::string_view a_s)
	{
		std::string o(a_s);
		for (auto& c : o) {
			if (c >= 'A' && c <= 'Z') {
				c = static_cast<char>(c - 'A' + 'a');
			}
		}
		return o;
	}

	// The declared type of object parameter `a_index` of `a_method`, for the functions this client calls itself or the server words by
	// hand (declarations: the game's own compiled scripts). `a_wire`: the type the server sent with the argument (its script's cast, so
	// the declared one); it is used for every other function. Empty: not known, the form's own type is the best guess.
	inline std::string ParamType(std::string_view a_method, std::size_t a_index, std::string_view a_wire = {})
	{
		struct Row
		{
			std::string_view method, type;
		};
		constexpr Row kFirst[] = {
			{ "additem", "Form" },
			{ "removeitem", "Form" },
			{ "equipitem", "Form" },
			{ "unequipitem", "Form" },
			{ "moveto", "ObjectReference" },
			{ "movetonode", "ObjectReference" },
			{ "pathtoreference", "ObjectReference" },
			{ "setvehicle", "ObjectReference" },
			{ "forcerefto", "ObjectReference" },
			{ "startcombat", "Actor" },
			{ "pushactoraway", "Actor" },
			{ "setrelationshiprank", "Actor" },
		};
		if (a_index == 0) {
			const auto m = Lower(a_method);
			for (const auto& r : kFirst) {
				if (m == r.method) {
					return std::string(r.type);
				}
			}
		}
		return std::string(a_wire);
	}
}
