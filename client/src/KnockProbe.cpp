#include "KnockProbe.h"

#include "Avatars.h"
#include "BrawlBodies.h"
#include "Gates.h"
#include "KnockHoldRules.h"
#include "Npcs.h"
#include "PuppetRules.h"

#include <atomic>
#include <cstring>
#include <format>
#include <map>
#include <sstream>

namespace shieldkin::knockprobe
{
	namespace
	{
		std::atomic<int>                      g_logged{ 0 };  // KnockExplosion lines (capped)
		std::map<RE::FormID, int>             g_knock;        // the knock state last seen, by actor (game thread)
		bool                                  g_installed = false;
		std::uintptr_t                        g_stub = 0;     // the entry's first 5 bytes, then a jump back

		std::string Off(const void* a_p)
		{
			const auto base = REL::Module::get().base();
			const auto a = reinterpret_cast<std::uintptr_t>(a_p);
			return a >= base && a < base + 0x4000000 ? std::format("+0x{:X}", a - base) : std::format("{:X}", a);  // (the image is ~0x3000000)
		}

		using KnockFn = void (*)(void*, RE::Actor*, const float*, float);

		// AIProcess::KnockExplosion(process, actor, location, magnitude) (+0x686920, se38858): logged, then the engine's own
		std::atomic<int> g_refused{ 0 };

		std::atomic<int> g_lifted{ 0 };

		// (r907, [Experimental] KnockLiftInCall; PuppetRules.h LiftRule) The engine's own KnockExplosion. For the knock-down BrawlBodies asked
		// for, on the game thread, a restrained puppet's restraint is off for this call only: the engine's gate (+0x5EB870, life state 6
		// refused) is tested and the knock state set before it returns. The bits are written directly, as Replica.h InCallLift does;
		// a call that left the actor in another life state leaves it so.
		// (r950, 2026-12-22) "Off the game thread the engine only queues the call" was wrong. The function's first test, +0x6488A0, is a mask of
		// the threads allowed to do the work now (mode +0x2FEB130's 0x74 == 1 and the thread's bit not in +0x2FFF0E0: true = queue it): a Papyrus
		// thread in the mask runs the gate and the knock-down itself. The lift compared thread ids, so there it stayed off, the gate refused
		// life state 6 without a word, and no game of build 458 showed a knock-down (puppet-lift-knockdown: knock state 0 through 6 asks).
		// KnockLiftByEngine 1: the engine's own test says whether this call does the work; 0: the thread id, as r907.
		// (r1071, 12-27) With KnockLiftEveryPass 1 that answer only names the pass in the log: the engine asks its test again inside the call and
		// may be told otherwise (PuppetRules.h LiftsThisPass).
		bool WorksHere()
		{
			if (!REL::Module::IsVR()) {
				return brawl::bodies::OnUpdateThread();  // (the offset is VR's; another game: r907's thread id)
			}
			static REL::Relocation<bool (*)()> queues{ REL::Offset(0x6488A0) };  // (VR 1.4.15; Install refuses any other binary)
			return !queues();
		}

		std::atomic<int> g_unlifted{ 0 };

		void CallEngine(void* a_process, RE::Actor* a_actor, const float* a_loc, float a_mag)
		{
			const auto id = a_actor ? a_actor->GetFormID() : 0u;
			const bool asked = id && brawl::bodies::KnockLiftAsked(id);
			const bool here = asked && (gates::Get().knockLiftByEngine ? WorksHere() : brawl::bodies::OnUpdateThread());
			const bool every = gates::Get().knockLiftEveryPass;  // (r1071; PuppetRules.h LiftsThisPass)
			if (asked && !here && !every && g_unlifted.fetch_add(1, std::memory_order_relaxed) < 40) {
				logger::info("bodies: {:08X} the server's knock-down passes here unlifted (thread {}): {}", id, GetCurrentThreadId(),
					gates::Get().knockLiftByEngine ? "the engine queues it, the queued call comes again" : "not the game thread (KnockLiftByEngine=0)");
			}
			auto*      st = puppet::LiftsThisPass(asked, every, here) ? a_actor->AsActorState() : nullptr;
			const int  life = st ? static_cast<int>(st->GetLifeState()) : -1;
			const bool was = st && brawl::knock::LeadIn(static_cast<int>(st->GetKnockState()));  // (an earlier pass took it already)
			const bool lift = st && puppet::LiftsInCall(life, true);
			if (lift) {
				st->actorState1.lifeState = RE::ACTOR_LIFE_STATE::kAlive;
			}
			reinterpret_cast<KnockFn>(g_stub)(a_process, a_actor, a_loc, a_mag);
			int called = life;  // the life state as the call left it
			if (lift) {
				called = static_cast<int>(st->GetLifeState());
				st->actorState1.lifeState = static_cast<RE::ACTOR_LIFE_STATE>(puppet::LifeAfterCall(true, called));
			}
			const int  ks = st ? static_cast<int>(st->GetKnockState()) : 0;
			const bool taken = !was && brawl::knock::LeadIn(ks);  // (the engine writes the lead-in before the call returns)
			if (st && every && !taken && !was && g_unlifted.fetch_add(1, std::memory_order_relaxed) < 200) {
				logger::info("bodies: {:08X} the server's knock-down {} (thread {}, knock state {}, life state {}{})", id,
					here ? "REFUSED by the engine on a pass that does the work" : "queued by the engine: the queued call comes again", GetCurrentThreadId(), ks, life,
					lift ? ", its restraint off for the call" : "");
			}
			if (lift && (taken || !every)) {
				const int after = static_cast<int>(st->GetLifeState());
				if (g_lifted.fetch_add(1, std::memory_order_relaxed) < 100) {
					// (the gym keeps `bodies:` lines: the probe puppet-lift-knockdown reads this one)
					logger::info("bodies: {:08X} the server's knock-down taken by the engine with its puppet restraint off for the call only (knock state {} after it, life state {} -> {}): never left to this game's AI (KnockLiftInCall), thread {}{}",
						id, ks, called, after, GetCurrentThreadId(), here ? "" : "; the engine's test said queue just before it and work inside it (KnockLiftEveryPass)");
				}
			}
		}

		void Thunk(void* a_process, RE::Actor* a_actor, const float* a_loc, float a_mag)
		{
			// PuppetNoLocalKnock: a server-run actor goes down here only by the server's word (KnockHoldRules.h OnLocalKnock)
			if (gates::Get().puppetNoLocalKnock && a_actor) {
				const auto id = a_actor->GetFormID();
				const bool serverRun = npcs::IsReplica(a_actor) || npcs::IsServerDriven(a_actor);  // (r1011: of the actor, a server-made one too)
				if (brawl::knock::OnLocalKnock(serverRun, brawl::bodies::KnockAsked(id)) == brawl::knock::LocalKnock::kRefuse) {
					if (g_refused.fetch_add(1, std::memory_order_relaxed) < 200) {
						logger::info("knock: the engine's knock-down of server NPC {:08X} refused here (from ({:.0f}, {:.0f}, {:.0f}) magnitude {:.2f}; called from {}): the server decides it (PuppetNoLocalKnock)",
							id, a_loc ? a_loc[0] : 0.0f, a_loc ? a_loc[1] : 0.0f, a_loc ? a_loc[2] : 0.0f, a_mag, Off(_ReturnAddress()));
					}
					return;
				}
			}
			if (!gates::Get().knockProbe) {
				CallEngine(a_process, a_actor, a_loc, a_mag);
				return;
			}
			if (g_logged.fetch_add(1, std::memory_order_relaxed) < 200) {
				void*      frames[8]{};
				const auto n = CaptureStackBackTrace(1, 8, frames, nullptr);
				std::string stack;
				for (USHORT i = 0; i < n; ++i) {
					stack += (i ? " " : "") + Off(frames[i]);
				}
				logger::info("knockprobe: KnockExplosion on {:08X} from ({:.0f}, {:.0f}, {:.0f}) magnitude {:.2f}; called from {} (thread {})",
					a_actor ? a_actor->GetFormID() : 0u, a_loc ? a_loc[0] : 0.0f, a_loc ? a_loc[1] : 0.0f, a_loc ? a_loc[2] : 0.0f, a_mag,
					Off(_ReturnAddress()), GetCurrentThreadId());
				logger::info("knockprobe: the stack above it: {}", stack);
			}
			CallEngine(a_process, a_actor, a_loc, a_mag);
		}
	}

	void Install()
	{
		if (g_installed || !(gates::Get().knockProbe || gates::Get().puppetNoLocalKnock) || !REL::Module::IsVR()) {
			return;
		}
		// the entry, read from the binary: mov rax,rsp; push rbp; push rdi; push r12 (48 8B C4 55 57 41 54): the first five
		// bytes are whole instructions with no RIP-relative operand, so they run as they are from the stub
		REL::Relocation<std::uintptr_t> entry{ REL::Offset(0x686920) };
		static constexpr std::uint8_t   kEntry[7]{ 0x48, 0x8B, 0xC4, 0x55, 0x57, 0x41, 0x54 };
		if (std::memcmp(reinterpret_cast<const void*>(entry.address()), kEntry, sizeof kEntry) != 0) {
			logger::warn("knockprobe: NOT installed: +0x686920 is not KnockExplosion's entry (mov rax,rsp; push rbp; push rdi; push r12)");
			return;
		}
		static SKSE::Trampoline tramp{ "shieldkin-knock-probe" };
		tramp.create(64);
		auto* stub = static_cast<std::uint8_t*>(tramp.allocate(5 + 14));
		std::memcpy(stub, kEntry, 5);
		const std::uint8_t jmp[6]{ 0xFF, 0x25, 0x00, 0x00, 0x00, 0x00 };  // jmp [rip+0] -> the address after it
		std::memcpy(stub + 5, jmp, sizeof jmp);
		const std::uintptr_t back = entry.address() + 5;
		std::memcpy(stub + 5 + sizeof jmp, &back, sizeof back);
		g_stub = reinterpret_cast<std::uintptr_t>(stub);
		tramp.write_branch<5>(entry.address(), reinterpret_cast<std::uintptr_t>(&Thunk));
		g_installed = true;
		logger::info("knockprobe: installed (KnockProbe {}, PuppetNoLocalKnock {}): KnockExplosion's entry hooked", gates::Get().knockProbe, gates::Get().puppetNoLocalKnock);
	}

	void Update()
	{
		if (!g_installed || !gates::Get().knockProbe) {
			return;
		}
		auto* lists = RE::ProcessLists::GetSingleton();
		if (!lists) {
			return;
		}
		for (auto& h : lists->highActorHandles) {
			auto a = h.get();
			if (!a || !a->Is3DLoaded()) {
				continue;
			}
			const auto* st = a->AsActorState();
			const int   ks = st ? static_cast<int>(st->GetKnockState()) : -1;
			auto [it, fresh] = g_knock.try_emplace(a->GetFormID(), ks);
			if (!fresh && it->second != ks) {
				logger::info("knockprobe: {:08X} knock state {} -> {} (dead {})", a->GetFormID(), it->second, ks, a->IsDead());
				it->second = ks;
			}
		}
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd.rfind("!knockprobe", 0) != 0) {
			return false;
		}
		std::istringstream in(a_cmd.substr(11));
		std::string        id, want;
		in >> id >> want;  // "!knockprobe <spell> [<target's base form>]"
		const auto wantBase = want.empty() ? 0u : static_cast<RE::FormID>(std::strtoul(want.c_str(), nullptr, 16));
		auto* p = RE::PlayerCharacter::GetSingleton();
		auto* spell = RE::TESForm::LookupByID<RE::MagicItem>(static_cast<RE::FormID>(std::strtoul(id.c_str(), nullptr, 16)));
		if (!p || !spell) {
			logger::info("knockprobe: no such spell '{}'", id);
			return true;
		}
		// the nearest loaded actor that is not a server puppet here (the engine's own rules apply to it), else the nearest
		RE::Actor* best = nullptr;
		RE::Actor* bestAny = nullptr;
		float      d = 1e9f, dAny = 1e9f;
		if (auto* lists = RE::ProcessLists::GetSingleton()) {
			for (auto& h : lists->highActorHandles) {
				auto a = h.get();
				if (!a || a.get() == p || !a->Is3DLoaded() || a->IsDead() || avatars::IsBody(a.get())) {  // (never another player's body)
					continue;
				}
				// a base asked for: only an actor of that base (the scene's placed copy), never a bystander (batch-1120-1115: the
				// host had walked out of the inn and the nearest actors were Riverwood's, who turned on it)
				if (wantBase != 0 && (!a->GetActorBase() || a->GetActorBase()->GetFormID() != wantBase)) {
					continue;
				}
				const float dist = a->GetPosition().GetDistance(p->GetPosition());
				if (dist < dAny) {
					dAny = dist, bestAny = a.get();
				}
				if (!npcs::IsReplica(a.get()) && dist < d) {
					d = dist, best = a.get();
				}
			}
		}
		auto* tgt = best ? best : bestAny;
		auto* caster = p->GetMagicCaster(RE::MagicSystem::CastingSource::kInstant);
		if (!tgt || !caster) {
			logger::info("knockprobe: no target (base {:08X}, 0 = any) or no caster for {:08X}", wantBase, spell->GetFormID());
			return true;
		}
		logger::info("knockprobe: casting {:08X} at {:08X} ({}, {:.0f} units away; knock state {})", spell->GetFormID(), tgt->GetFormID(),
			best ? "not a puppet here" : "a puppet here: no other actor loaded", tgt->GetPosition().GetDistance(p->GetPosition()),
			tgt->AsActorState() ? static_cast<int>(tgt->AsActorState()->GetKnockState()) : -1);
		caster->CastSpellImmediate(spell, false, tgt, 1.0f, false, 0.0f, p);
		return true;
	}
}
