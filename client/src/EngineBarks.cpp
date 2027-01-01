#include "EngineBarks.h"

#include "Gates.h"
#include "Net.h"
#include "Unresolved.h"

#include <atomic>
#include <charconv>
#include <cstring>
#include <string_view>

namespace shieldkin::enginebarks
{
	namespace
	{
		std::uintptr_t   g_helloStub = 0, g_sayStub = 0, g_combatStub = 0;  // each entry's first bytes, then a jump back
		std::atomic<int> g_hellos{ 0 }, g_says{ 0 }, g_combats{ 0 };
		bool             g_installed = false;

		// (r899) the subtypes the server says (`shieldkin.barks allow <cat>:<sub> ..`, sent at join; server-rs/src/barks.rs): a subtype
		// names its category (the engine's subtype table). Until a list comes, every line is blocked (r898's rule, an r898 server).
		std::atomic<std::uint64_t> g_allow[2]{ 0, 0 };
		std::atomic<bool>          g_listed{ false };

		bool Allowed(std::uint32_t a_sub)
		{
			if (!g_listed.load(std::memory_order_acquire)) {
				return true;
			}
			return a_sub < 128 && (g_allow[a_sub / 64].load(std::memory_order_relaxed) >> (a_sub % 64) & 1) != 0;
		}

		constexpr std::uint32_t kHelloSub = 79, kIdleSub = 94;

		// SE 36376 (+0x5E2270): the actor says its greeting (Ghidra over 1.4.15: void (Actor*, second argument))
		using HelloFn = void (*)(RE::Actor*, std::uint64_t);
		// SE 38350 (+0x6580B0): the process's actor says a line of (category, subtype) the Story Manager picks; true when one began
		using SayFn = bool (*)(void*, RE::Actor*, std::uint32_t, std::uint32_t, RE::TESObjectREFR*, std::uint64_t, std::uint8_t, std::uint8_t, std::uint8_t, std::uint8_t);

		bool Blocked(RE::Actor* a_actor)
		{
			return a_actor && net::MyId() != 0 && gates::Get().blockEngineBarks && a_actor != RE::PlayerCharacter::GetSingleton();
		}

		// SE 43467 (+0x7940F0): say a combat line (actor, target, category, subtype, force, the combat controller): true when one began
		using CombatFn = std::uint8_t (*)(void*, RE::Actor*, RE::TESObjectREFR*, std::int32_t, std::int32_t, std::uint8_t, void*);

		void HelloThunk(RE::Actor* a_actor, std::uint64_t a_2)
		{
			if (Blocked(a_actor) && Allowed(kHelloSub)) {
				if (g_hellos.fetch_add(1, std::memory_order_relaxed) < 50) {
					logger::info("barks: this engine's Hello by {:08X} not said: the server picks every NPC's Hello (BlockEngineBarks)", a_actor->GetFormID());
				}
				return;
			}
			reinterpret_cast<HelloFn>(g_helloStub)(a_actor, a_2);
		}

		bool SayThunk(void* a_proc, RE::Actor* a_actor, std::uint32_t a_cat, std::uint32_t a_sub, RE::TESObjectREFR* a_target, std::uint64_t a_6,
			std::uint8_t a_7, std::uint8_t a_8, std::uint8_t a_9, std::uint8_t a_10)
		{
			// (r899) only a line the server says: idle chatter's (7, 94) is SE 38601's, at no target (another (7, 94) stays the engine's)
			if (Blocked(a_actor) && Allowed(a_sub) && (a_sub != kIdleSub || a_target == nullptr)) {
				if (g_says.fetch_add(1, std::memory_order_relaxed) < 50) {
					logger::info("barks: this engine's ({}, {}) line by {:08X} not said: an NPC's own lines are the server's (BlockEngineBarks)", a_cat, a_sub, a_actor->GetFormID());
				}
				return false;
			}
			return reinterpret_cast<SayFn>(g_sayStub)(a_proc, a_actor, a_cat, a_sub, a_target, a_6, a_7, a_8, a_9, a_10);
		}

		std::uint8_t CombatThunk(void* a_mgr, RE::Actor* a_actor, RE::TESObjectREFR* a_target, std::int32_t a_cat, std::int32_t a_sub, std::uint8_t a_force, void* a_ctrl)
		{
			if (Blocked(a_actor) && a_sub >= 0 && Allowed(static_cast<std::uint32_t>(a_sub))) {
				if (g_combats.fetch_add(1, std::memory_order_relaxed) < 50) {
					logger::info("barks: this engine's combat line ({}, {}) by {:08X} not said: the server says it (BlockEngineBarks)", a_cat, a_sub, a_actor->GetFormID());
				}
				return 0;
			}
			return reinterpret_cast<CombatFn>(g_combatStub)(a_mgr, a_actor, a_target, a_cat, a_sub, a_force, a_ctrl);
		}

		// The entry's first a_n bytes (whole instructions, no RIP-relative operand) copied to a stub that jumps back; the entry branches to
		// a_thunk. Returns the stub, 0 when the bytes are not the expected ones (another plugin's hook?).
		std::uintptr_t Hook(SKSE::Trampoline& a_tramp, std::uintptr_t a_offset, const std::uint8_t* a_bytes, std::size_t a_n, std::uintptr_t a_thunk)
		{
			if (!REL::Module::IsVR()) {
				return 0;  // (SkyrimVR 1.4.15's entries only)
			}
			REL::Relocation<std::uintptr_t> entry{ REL::Offset(a_offset) };
			if (std::memcmp(reinterpret_cast<const void*>(entry.address()), a_bytes, a_n) != 0) {
				return 0;
			}
			auto* stub = static_cast<std::uint8_t*>(a_tramp.allocate(a_n + 14));
			std::memcpy(stub, a_bytes, a_n);
			const std::uint8_t jmp[6]{ 0xFF, 0x25, 0x00, 0x00, 0x00, 0x00 };  // jmp [rip+0] -> the address after it
			std::memcpy(stub + a_n, jmp, sizeof jmp);
			const std::uintptr_t back = entry.address() + a_n;
			std::memcpy(stub + a_n + sizeof jmp, &back, sizeof back);
			a_tramp.write_branch<5>(entry.address(), a_thunk);
			return reinterpret_cast<std::uintptr_t>(stub);
		}
	}

	void Install()
	{
		if (g_installed || !gates::Get().blockEngineBarks || !REL::Module::IsVR()) {
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-engine-barks" };
		tramp.create(192);
		// (Ghidra over 1.4.15, out/reports/r898/g_entries.txt) +0x5E2270: push rsi (40 56); push rdi; push r14; sub rsp,0x50 (48 83 EC 50): 9 bytes
		static constexpr std::uint8_t kHello[9]{ 0x40, 0x56, 0x57, 0x41, 0x56, 0x48, 0x83, 0xEC, 0x50 };
		// +0x6580B0: mov rax,rsp (48 8B C4); push rdi; push r12 (41 54); push r13 (41 55): 8 bytes
		static constexpr std::uint8_t kSay[8]{ 0x48, 0x8B, 0xC4, 0x57, 0x41, 0x54, 0x41, 0x55 };
		g_helloStub = Hook(tramp, 0x5E2270, kHello, sizeof kHello, reinterpret_cast<std::uintptr_t>(&HelloThunk));
		g_sayStub = Hook(tramp, 0x6580B0, kSay, sizeof kSay, reinterpret_cast<std::uintptr_t>(&SayThunk));
		// (r899, out/reports/r899/g_entry_mult.txt) +0x7940F0 SayCombatDialogue: push rsi (40 56); push r14 (41 56); push r15 (41 57);
		// sub rsp,0xB0 (48 81 EC B0 00 00 00): 13 bytes (the next is RIP-relative: not copied)
		static constexpr std::uint8_t kCombat[13]{ 0x40, 0x56, 0x41, 0x56, 0x41, 0x57, 0x48, 0x81, 0xEC, 0xB0, 0x00, 0x00, 0x00 };
		g_combatStub = Hook(tramp, 0x7940F0, kCombat, sizeof kCombat, reinterpret_cast<std::uintptr_t>(&CombatThunk));
		g_installed = true;
		logger::info("barks: BlockEngineBarks: Hello {}, say-a-subtype {}, combat lines {} (in a session the lines the server says are its own)",
			g_helloStub ? "hooked" : "NOT hooked (+0x5E2270 is not the greeting's entry: another plugin's hook?)",
			g_sayStub ? "hooked" : "NOT hooked (+0x6580B0 is not its entry: another plugin's hook?)",
			g_combatStub ? "hooked" : "NOT hooked (+0x7940F0 is not SayCombatDialogue's entry: another plugin's hook?)");
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		// (r899) `shieldkin.barks allow <cat>:<sub> ..`: the lines the server says; this game's engine is kept from saying exactly these
		if (a_event.ns != "shieldkin.barks" || a_event.name != "allow") {
			return;
		}
		std::uint64_t bits[2]{ 0, 0 };
		std::string_view s = a_event.payload;
		std::string      named;
		while (!s.empty()) {
			const auto sp = s.find(' ');
			const auto w = s.substr(0, sp);
			s = sp == std::string_view::npos ? std::string_view{} : s.substr(sp + 1);
			const auto colon = w.find(':');
			std::uint32_t sub = 0;
			if (colon == std::string_view::npos || std::from_chars(w.data() + colon + 1, w.data() + w.size(), sub).ec != std::errc{} || sub >= 128) {
				if (!w.empty() && w != "allow") {
					unresolved::Payload("barks allow", w);
				}
				continue;  // (the leading `allow`, or a word not a pair)
			}
			bits[sub / 64] |= std::uint64_t{ 1 } << (sub % 64);
			named += named.empty() ? std::string(w) : " " + std::string(w);
		}
		g_allow[0].store(bits[0], std::memory_order_relaxed);
		g_allow[1].store(bits[1], std::memory_order_relaxed);
		g_listed.store(true, std::memory_order_release);
		logger::info("barks: the server says [{}]: only those are kept from this engine (BlockEngineBarks)", named);
	}
}
