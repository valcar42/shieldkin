#include "Pickpocket.h"

#include "Gates.h"
#include "MainThread.h"
#include "Net.h"
#include "Npcs.h"
#include "Quests.h"
#include "Spawns.h"
#include "Unresolved.h"

#include <atomic>
#include <charconv>
#include <cstring>
#include <format>
#include <string_view>

namespace shieldkin::pickpocket
{
	namespace
	{
		bool                       g_installed = false;
		std::uintptr_t             g_stub = 0;  // the entry's first 7 bytes, then a jump back
		std::atomic<std::uint32_t> g_nextId{ 1 };
		std::atomic<int>           g_logged{ 0 };

		// PlayerCharacter::AttemptPickpocket(player, target, the inventory entry, count, fromContainer). (r896) The fifth argument is TRUE
		// for a TAKE: the container menu's transfer 0x140889B50 passes its direction, and its false branch is the player's RemoveItem into
		// the target (a give: "You cannot remove Quest Items"); 0x1401E9C20 counts every item's value only when it is true. r894 read it
		// as `give` and so refused every take and sent every give as a take (CommonLibSSE: `bool a_fromContainer = true`).
		using AttemptFn = bool (*)(RE::PlayerCharacter*, RE::TESObjectREFR*, RE::InventoryEntryData*, std::int32_t, bool);

		bool Thunk(RE::PlayerCharacter* a_player, RE::TESObjectREFR* a_target, RE::InventoryEntryData* a_entry, std::int32_t a_count, bool a_fromContainer)
		{
			if (net::MyId() == 0 || !gates::Get().blockPickpocketRoll) {
				return reinterpret_cast<AttemptFn>(g_stub)(a_player, a_target, a_entry, a_count, a_fromContainer);
			}
			const bool give = !a_fromContainer;
			auto* obj = a_entry ? a_entry->object : nullptr;  // (the field: windows.h #defines GetObject as GetObjectA)
			const auto target = a_target ? quests::ToServer(npcs::ListId(a_target)) : 0u;  // (r1011: a server-made one by its NetId)
			const auto item = obj ? quests::ToServer(obj->GetFormID()) : 0u;
			const bool log = g_logged.fetch_add(1, std::memory_order_relaxed) < 200;
			if (!target || !item || a_count <= 0) {
				if (log) {
					logger::info("pickpocket: this engine's attempt (target {:08X}, item {:08X} x{}, give {}) refused: no server id", target, item, a_count, give);
				}
				return false;
			}
			// (r896) a give (reverse pickpocket) goes to the server too, judged by the same rule (SK_PICKPOCKET_GIVE on the server)
			const auto id = g_nextId.fetch_add(1, std::memory_order_relaxed);
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, "shieldkin.coop", "pickpocket", std::format("{:08X} {:08X} {} #{}{}", target, item, a_count, id, give ? " give" : "") };
			net::SendReliable(sk::net::Encode(m));
			if (log) {
				logger::info("pickpocket: asked the server: {:08X} {:08X} x{} #{}{} (this engine's roll not run: BlockPickpocketRoll)", target, item, a_count, id, give ? " give" : "");
			}
			return false;  // the menu keeps the item: the server's verdict moves it
		}

		std::uint32_t Hex(std::string_view a_s)
		{
			std::uint32_t v = 0;
			std::from_chars(a_s.data(), a_s.data() + a_s.size(), v, 16);
			return v;
		}
	}

	void Attempt(RE::TESObjectREFR* a_target, RE::TESBoundObject* a_item)
	{
		if (net::MyId() == 0 || !gates::Get().blockPickpocketRoll || !a_target || !a_item) {
			return;  // (never this engine's own roll from a dev line)
		}
		RE::InventoryEntryData entry(a_item, 1);
		Thunk(RE::PlayerCharacter::GetSingleton(), a_target, &entry, 1, true);
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		// `crime pickpocket <thief> <target> <item>:<n> stolen|given <chance> <roll>` / `caught <chance> <roll> crime <faction> <gold> [hostile]|none` /
		// `unjudged`. A hostile victim's fight is the server's (fights), not this line's.
		if (a_event.ns != "shieldkin.sim" || a_event.name != "crime" || !a_event.payload.starts_with("pickpocket ") || !gates::Get().blockPickpocketRoll) {
			return;
		}
		std::vector<std::string_view> w;
		for (std::string_view s = a_event.payload; !s.empty();) {
			const auto sp = s.find(' ');
			w.push_back(s.substr(0, sp));
			s = sp == std::string_view::npos ? std::string_view{} : s.substr(sp + 1);
		}
		if (w.size() < 5) {
			unresolved::Payload("sim crime pickpocket", a_event.payload);
			return;
		}
		std::uint16_t thief = 0;
		std::from_chars(w[1].data(), w[1].data() + w[1].size(), thief);
		const auto target = Hex(w[2]);
		const auto colon = w[3].find(':');
		const auto wireItem = Hex(w[3].substr(0, colon));
		const auto item = quests::ToLocal(wireItem);
		std::int32_t count = 0;
		if (colon != std::string_view::npos) {
			std::from_chars(w[3].data() + colon + 1, w[3].data() + w[3].size(), count);
		}
		const std::string verdict(w[4]);
		const bool mine = thief == net::MyId();
		logger::info("pickpocket: the server: {}", a_event.payload);
		mainthread::Post("pickpocket.verdict", mainthread::Kind::kWorld, [target, item, wireItem, count, verdict, mine] {
			auto* ref = spawns::RefOf(target);
			auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(item);
			if (!ref && (verdict == "stolen" || verdict == "given")) {
				unresolved::Ref("sim crime pickpocket", target, unresolved::kAnyActor, "LOST: the item's move is not made here");
			}
			if (!obj && (verdict == "stolen" || verdict == "given")) {
				unresolved::Record("sim crime pickpocket", wireItem);
			}
			if (verdict == "stolen" && ref && obj && count > 0) {
				// the item leaves the target in every game; the thief's game takes it
				ref->RemoveItem(obj, count, mine ? RE::ITEM_REMOVE_REASON::kSteal : RE::ITEM_REMOVE_REASON::kRemove, nullptr, mine ? RE::PlayerCharacter::GetSingleton() : nullptr);
			} else if (verdict == "given" && ref && obj && count > 0) {
				// (r896) the item goes into the target in every game: out of the thief's own inventory in the thief's game
				if (mine) {
					RE::PlayerCharacter::GetSingleton()->RemoveItem(obj, count, RE::ITEM_REMOVE_REASON::kStoreInContainer, nullptr, ref);
				} else {
					ref->AddObjectToContainer(obj, nullptr, count, nullptr);
				}
			} else if (verdict == "caught" && mine) {
				RE::SendHUDMessage::ShowHUDMessage("You've been caught pickpocketing");
				if (auto* q = RE::UIMessageQueue::GetSingleton()) {
					q->AddMessage(RE::ContainerMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kHide, nullptr);
				}
			}
		});
	}

	void Install()
	{
		if (g_installed || !gates::Get().blockPickpocketRoll || !REL::Module::IsVR()) {
			return;
		}
		// the entry (Ghidra over 1.4.15, out/reports/r894/pp_entry.txt): mov [rsp+0x18],rbx; push rbp; push rdi (48 89 5C 24 18 55 57): seven
		// bytes of whole instructions with no RIP-relative operand, so they run as they are from the stub
		REL::Relocation<std::uintptr_t> entry{ REL::Offset(0x6D58A0) };
		static constexpr std::uint8_t   kEntry[7]{ 0x48, 0x89, 0x5C, 0x24, 0x18, 0x55, 0x57 };
		if (std::memcmp(reinterpret_cast<const void*>(entry.address()), kEntry, sizeof kEntry) != 0) {
			logger::warn("pickpocket: BlockPickpocketRoll NOT installed: +0x6D58A0 is not AttemptPickpocket's entry (mov [rsp+0x18],rbx; push rbp; push rdi): another plugin's hook?");
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-pickpocket" };
		tramp.create(64);
		auto* stub = static_cast<std::uint8_t*>(tramp.allocate(sizeof kEntry + 14));
		std::memcpy(stub, kEntry, sizeof kEntry);
		const std::uint8_t jmp[6]{ 0xFF, 0x25, 0x00, 0x00, 0x00, 0x00 };  // jmp [rip+0] -> the address after it
		std::memcpy(stub + sizeof kEntry, jmp, sizeof jmp);
		const std::uintptr_t back = entry.address() + sizeof kEntry;
		std::memcpy(stub + sizeof kEntry + sizeof jmp, &back, sizeof back);
		g_stub = reinterpret_cast<std::uintptr_t>(stub);
		tramp.write_branch<5>(entry.address(), reinterpret_cast<std::uintptr_t>(&Thunk));
		g_installed = true;
		logger::info("pickpocket: BlockPickpocketRoll installed: AttemptPickpocket's entry hooked (in a session the server rolls and judges every pickpocket)");
	}
}
