#pragma once
// Engine-free rule for a condition list (CTDA items) as the engine folds it (tested in client/test/puppet_rules_test.cpp).

namespace shieldkin::conditions
{
	// A condition list is ANDs of OR groups: an item flagged OR joins the next one into its group, and the list holds when every group
	// holds (a group holds when any of its items does). A trailing group of ORs with no closing item is a group too. An empty list holds.
	// `a_items` is walked once in order; `a_true(item)` answers one item (TESConditionItem::IsTrue with the caller's params) and
	// `a_or(item)` its OR flag. An item is still asked after its group already holds: the engine asks every item too.
	template <class Range, class TrueFn, class OrFn>
	bool Hold(const Range& a_items, TrueFn&& a_true, OrFn&& a_or)
	{
		bool group = false, open = false;
		for (const auto& item : a_items) {
			const bool t = a_true(item);
			group = group || t;
			open = true;
			if (!a_or(item)) {
				if (!group) {
					return false;
				}
				group = false, open = false;
			}
		}
		return !open || group;
	}
}
