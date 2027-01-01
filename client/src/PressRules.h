#pragma once

#include <cstddef>
#include <cstdint>
#include <vector>

// (r1049, 12-26) Our player's press on a thing whose OnActivate this game drops because the server runs it (Quests.cpp OwnUseDropped, r974)
// must reach the server, once. The press was told from the base form's Activate alone (Arbitration.cpp Thunk), and the engine's ActivateRef
// raises the activate event (so the script's OnActivate) for a reference whose activation is blocked without calling the base's Activate
// (docs/re/INTERACTION.md 3 and 3.1): Bleak Falls' chain 000C3B27, blocked as a trap's trigger, was pulled three times, its script dropped
// three times, the server told never. So the event owes a press; the base's Activate, when the engine reaches it, settles the debt (it tells
// the press itself, or has its own reason not to: a claim, a get-up from a seat); what is still owed at the next frame is told.
// No engine types. Run by tools/test/test_assault_rules.py client/test/press_rules_test.cpp.
namespace shieldkin::press
{
	// The event and the base's Activate are one engine call (ShieldKin-Bjorn.log of r739, chain 000460CA: the same millisecond, the event
	// first). What one of them left for the other is looked at by a frame only once it is this old.
	inline constexpr double kOneCall = 0.05;

	// Whether our player's activate event owes the server a press.
	struct Event
	{
		bool gate{};     // [Experimental] PressFromEvent
		bool armed{};    // the press is the server's input here (PlayerUseInput, the hooks in, a server)
		bool servers{};  // this game drops its OnActivate: quests::UseIsServers, the drop's own list
		bool told{};     // the server's word being shown (ActivateAsTold), or our own replay of a grant: no press
		bool voting{};   // a vote holds everyone: nothing is used
	};
	inline bool Owes(const Event& a_e) { return a_e.gate && a_e.armed && a_e.servers && !a_e.told && !a_e.voting; }

	class Book
	{
	public:
		// our player's activate event on a_form, which Owes
		void OnEvent(std::uint32_t a_form, double a_now)
		{
			if (Take(reached, a_form)) {
				return;  // (the base's Activate came first: settled there)
			}
			if (owed.size() < kMost) {
				owed.push_back({ a_form, a_now });
			}
		}
		// the engine reached the base form's Activate for our player's use of a_form
		void OnBase(std::uint32_t a_form, double a_now)
		{
			if (!Take(owed, a_form) && reached.size() < kMost) {
				reached.push_back({ a_form, a_now });
			}
		}
		// the presses to tell now: events whose base Activate never came, oldest first, each once
		std::vector<std::uint32_t> Due(double a_now)
		{
			std::vector<std::uint32_t> out;
			std::erase_if(owed, [&](const One& o) {
				const bool due = a_now - o.at >= kOneCall;
				if (due) {
					out.push_back(o.form);
				}
				return due;
			});
			std::erase_if(reached, [&](const One& o) { return a_now - o.at >= kOneCall; });
			return out;
		}

	private:
		struct One
		{
			std::uint32_t form{};
			double        at{};
		};
		static constexpr std::size_t kMost = 64;

		// (whatever its age: Due never runs inside the engine's call, however long a hitch makes that call, and it forgets what is old)
		static bool Take(std::vector<One>& a_from, std::uint32_t a_form)
		{
			for (auto it = a_from.begin(); it != a_from.end(); ++it) {
				if (it->form == a_form) {
					a_from.erase(it);
					return true;
				}
			}
			return false;
		}
		std::vector<One> owed, reached;
	};
}
