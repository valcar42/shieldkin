#include "Unresolved.h"

#include "Gates.h"
#include "Quests.h"

#include <mutex>

namespace shieldkin::unresolved
{
	namespace
	{
		std::mutex g_lock;  // (a leaf: nothing is called under it)
		Book       g_book;

		Found Look(std::uint32_t a_local, bool a_actor)
		{
			auto* form = a_local ? RE::TESForm::LookupByID(a_local) : nullptr;
			if (!form) {
				return Found::kNothing;
			}
			return (a_actor ? form->As<RE::Actor>() != nullptr : form->As<RE::TESObjectREFR>() != nullptr) ? Found::kRight : Found::kOther;
		}
	}

	namespace
	{
		// a_why: called only when the line is to be said (nothing is formatted for a word that waits, however often it is looked at)
		template <class Why>
		bool Say(std::string_view a_word, std::uint32_t a_id, Kind a_kind, Why a_why)
		{
			auto        say = Book::Say::kNothing;
			std::size_t n = 0;
			{
				std::scoped_lock l(g_lock);
				say = g_book.Take(a_word, a_id, a_kind);
				n = g_book.Count(a_kind);
			}
			if (say == Book::Say::kNothing) {
				return false;
			}
			const auto line = say == Book::Say::kLine ? Line(a_word, a_id, a_kind, a_why()) : Total(a_kind, n);
			if (a_kind == Kind::kCannot) {
				logger::warn("{}", line);
			} else {
				logger::info("{}", line);
			}
			return say == Book::Say::kLine;
		}
	}

	bool Note(std::string_view a_word, std::uint32_t a_id, Kind a_kind, std::string_view a_why)
	{
		return gates::Get().unresolvedLoud && Say(a_word, a_id, a_kind, [&] { return a_why; });
	}

	void Payload(std::string_view a_word, std::string_view a_payload)
	{
		if (gates::Get().unresolvedLoud) {
			Say(a_word, FirstId(a_payload), Kind::kCannot, [&] { return std::format("does not parse: '{}'", a_payload.substr(0, 100)); });
		}
	}

	void Ref(std::string_view a_word, std::uint32_t a_id, unsigned a_carries, std::string_view a_then, bool a_actor)
	{
		if (!gates::Get().unresolvedLoud) {
			return;
		}
		const auto local = quests::ToLocal(a_id);
		const auto v = OfRef(a_id, a_carries, quests::LoadOrderMapped(), local, Look(local, a_actor));
		Say(a_word, a_id, v.kind, [&] { return v.kind == Kind::kCannot ? std::string(v.why) : std::format("{}; {}", v.why, a_then); });
	}

	void Record(std::string_view a_word, std::uint32_t a_id)
	{
		if (!gates::Get().unresolvedLoud) {
			return;
		}
		const auto local = quests::ToLocal(a_id);
		const auto v = OfRecord(a_id, quests::LoadOrderMapped(), local, local && RE::TESForm::LookupByID(local) ? Found::kOther : Found::kNothing);
		Note(a_word, a_id, v.kind, v.why);
	}

	void Forget(const char* a_why)
	{
		std::size_t yet = 0, never = 0;
		{
			std::scoped_lock l(g_lock);
			yet = g_book.Count(Kind::kNotHereYet), never = g_book.Count(Kind::kCannot);
			g_book.Clear();
		}
		if (yet || never) {
			logger::info("unresolved-book: {} not here yet and {} CANNOT BE HERE so far; said again from here on ({})", yet, never, a_why);
		}
	}
}
